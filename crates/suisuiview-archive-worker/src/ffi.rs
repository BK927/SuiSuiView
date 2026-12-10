//! The libarchive read API the worker uses (archive.h, archive_entry.h).

use std::ffi::{c_char, c_int, c_void, CStr};

#[repr(C)]
pub struct Archive {
    _opaque: [u8; 0],
}

#[repr(C)]
pub struct ArchiveEntry {
    _opaque: [u8; 0],
}

pub const ARCHIVE_EOF: c_int = 1;
pub const ARCHIVE_OK: c_int = 0;
pub const ARCHIVE_WARN: c_int = -20;
pub const ARCHIVE_FATAL: c_int = -30;

/// `archive_read_callback`: points at the next block of input and returns
/// its length, 0 at the end or -1 after an error.
pub type ReadCallback =
    unsafe extern "C" fn(*mut Archive, *mut c_void, *mut *const c_void) -> isize;
/// `archive_skip_callback`: bytes skipped forward, 0 to have libarchive read
/// and discard instead, or -1 after an error.
pub type SkipCallback = unsafe extern "C" fn(*mut Archive, *mut c_void, i64) -> i64;

/// `AE_IF*` file types (`__LA_MODE_T` is `unsigned short` on Windows).
pub const AE_IFMT: u16 = 0o170000;
pub const AE_IFDIR: u16 = 0o040000;
pub const AE_IFREG: u16 = 0o100000;
pub const AE_IFLNK: u16 = 0o120000;

const CP_OEMCP: u32 = 1;

#[link(name = "kernel32")]
extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        flags: u32,
        multi_byte: *const u8,
        multi_byte_len: i32,
        wide: *mut u16,
        wide_len: i32,
    ) -> i32;
}

/// `bytes` decoded in this PC's OEM code page.
pub fn oem_text(bytes: &[u8]) -> Option<String> {
    let len = i32::try_from(bytes.len()).ok()?;
    // SAFETY: sizing call with a valid input slice and no output buffer.
    let units =
        unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if units <= 0 {
        return None;
    }
    let mut wide = vec![0_u16; units as usize];
    // SAFETY: `wide` holds exactly the `units` code units asked for above.
    let written =
        unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), units) };
    (written == units).then(|| String::from_utf16_lossy(&wide))
}

extern "C" {
    pub fn archive_read_new() -> *mut Archive;
    pub fn archive_read_support_format_rar(archive: *mut Archive) -> c_int;
    pub fn archive_read_support_format_rar5(archive: *mut Archive) -> c_int;
    pub fn archive_read_set_read_callback(archive: *mut Archive, read: ReadCallback) -> c_int;
    pub fn archive_read_set_skip_callback(archive: *mut Archive, skip: SkipCallback) -> c_int;
    pub fn archive_read_set_callback_data(archive: *mut Archive, data: *mut c_void) -> c_int;
    pub fn archive_read_open1(archive: *mut Archive) -> c_int;
    pub fn archive_read_next_header(archive: *mut Archive, entry: *mut *mut ArchiveEntry) -> c_int;
    pub fn archive_read_data_block(
        archive: *mut Archive,
        buffer: *mut *const c_void,
        size: *mut usize,
        offset: *mut i64,
    ) -> c_int;
    pub fn archive_read_data_skip(archive: *mut Archive) -> c_int;
    pub fn archive_read_free(archive: *mut Archive) -> c_int;
    pub fn archive_error_string(archive: *mut Archive) -> *const c_char;
    pub fn archive_set_error(archive: *mut Archive, error: c_int, format: *const c_char, ...);

    pub fn archive_entry_pathname_w(entry: *mut ArchiveEntry) -> *const u16;
    pub fn archive_entry_pathname_utf8(entry: *mut ArchiveEntry) -> *const c_char;
    pub fn archive_entry_size(entry: *mut ArchiveEntry) -> i64;
    pub fn archive_entry_size_is_set(entry: *mut ArchiveEntry) -> c_int;
    pub fn archive_entry_filetype(entry: *mut ArchiveEntry) -> u16;
    pub fn archive_entry_hardlink(entry: *mut ArchiveEntry) -> *const c_char;
    pub fn archive_entry_is_data_encrypted(entry: *mut ArchiveEntry) -> c_int;
}

/// libarchive's message for the last error, without paths (callers never
/// pass a failed open's message on).
pub fn error_text(archive: *mut Archive) -> String {
    // SAFETY: `archive` is a live handle; libarchive returns null or a
    // NUL-terminated string owned by the handle, copied before any other call.
    unsafe {
        let text = archive_error_string(archive);
        if text.is_null() {
            return "unknown libarchive error".to_owned();
        }
        CStr::from_ptr(text).to_string_lossy().into_owned()
    }
}

/// The entry's path as UTF-8, preferring libarchive's wide form.
pub fn entry_name(entry: *mut ArchiveEntry) -> Option<String> {
    // SAFETY: `entry` belongs to the archive's current header; the returned
    // strings live until the next header and are copied here.
    unsafe {
        let wide = archive_entry_pathname_w(entry);
        if !wide.is_null() {
            let mut length = 0;
            while *wide.add(length) != 0 {
                length += 1;
            }
            let units = std::slice::from_raw_parts(wide, length);
            return Some(String::from_utf16_lossy(units));
        }
        let utf8 = archive_entry_pathname_utf8(entry);
        if !utf8.is_null() {
            return Some(CStr::from_ptr(utf8).to_string_lossy().into_owned());
        }
    }
    None
}

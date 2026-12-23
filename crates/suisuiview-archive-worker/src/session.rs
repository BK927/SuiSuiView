//! One open archive: its listing and a libarchive reader positioned in it.
//!
//! libarchive reads RAR front to back. The reader stays where the last
//! request left it, so reading the next entry costs only what lies between;
//! a request for an entry already passed reopens the archive. In a solid
//! archive every entry passed must be decoded, so `Read` may name entries to
//! send along on the way (`keep`) instead of throwing that work away.
//!
//! The archive file is opened here, not by libarchive, and handed to it
//! through read callbacks: Rust shares delete access, so an open book can
//! still be renamed or deleted. libarchive's own file opener shares only
//! read and write access, which blocks both while the book is open.

use crate::ffi;
use crate::scan::{self, Scan, ScanError, ScannedFile};
use crate::wire::{self, ArchiveInfo, EntryInfo, ErrorCode, Unsupported};
use std::ffi::{c_int, c_void, CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStringExt;
use std::time::{Duration, Instant};

/// libarchive's read buffer for the file.
const READ_BLOCK_BYTES: usize = 256 * 1024;
/// Longest quiet stretch while working before the viewer is told "still
/// working" (its timeout is several seconds).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Solid entries larger than this are drained block by block, so the viewer
/// keeps hearing progress; smaller ones use libarchive's faster skip.
const SKIP_IN_ONE_CALL_BYTES: u64 = 64 * 1024 * 1024;

pub struct Session {
    path: OsString,
    entries: Vec<Listed>,
    solid: bool,
    reader: Option<Reader>,
}

struct Listed {
    size: u64,
    dir: bool,
    encrypted: bool,
}

/// Answers go out through `Out`, which also paces progress messages.
pub struct Out<W: Write> {
    writer: W,
    last_message: Instant,
}

impl<W: Write> Out<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            last_message: Instant::now(),
        }
    }

    pub fn send(&mut self, write: impl FnOnce(&mut W) -> io::Result<()>) -> io::Result<()> {
        write(&mut self.writer)?;
        self.last_message = Instant::now();
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }

    fn progress(&mut self) -> io::Result<()> {
        if self.last_message.elapsed() >= PROGRESS_INTERVAL {
            self.send(|writer| wire::write_progress(writer))?;
            self.writer.flush()?;
        }
        Ok(())
    }
}

/// A failure that ends the request: the code and libarchive's detail.
pub struct Failure {
    pub code: ErrorCode,
    pub message: String,
}

impl Failure {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl Session {
    /// Opens and lists the archive, sending the `Entry` messages. The caller
    /// sends `Opened` or `Failed`.
    pub fn open<W: Write>(
        path: Vec<u16>,
        out: &mut Out<W>,
    ) -> io::Result<Result<(Self, ArchiveInfo), Failure>> {
        let os_path = OsString::from_wide(&path);
        let mut file = match File::open(&os_path) {
            Ok(file) => file,
            Err(error) => return Ok(Err(Failure::new(ErrorCode::Io, error.to_string()))),
        };
        let scanned = match scan::scan(&mut file, &mut || out.progress()) {
            Ok(scan) => scan,
            Err(ScanError::NotRar) => return Ok(Err(Failure::new(ErrorCode::NotRar, ""))),
            Err(ScanError::Io(error)) => {
                return Ok(Err(Failure::new(ErrorCode::Io, error.to_string())))
            }
        };
        drop(file);
        if let Some(failure) = refuse(&scanned) {
            return Ok(Err(failure));
        }
        let mut session = Self {
            path: os_path,
            entries: Vec::new(),
            solid: scanned.solid,
            reader: None,
        };
        let listed = if scanned.version == 5 {
            Ok(scanned.files.iter().map(rar5_entry).collect::<Vec<_>>())
        } else {
            session.list_rar4(&scanned, out)?
        };
        let listed = match listed {
            Ok(listed) => listed,
            Err(failure) => return Ok(Err(failure)),
        };
        if listed.is_empty() {
            let reason = scanned.damaged.unwrap_or("no entries");
            return Ok(Err(Failure::new(ErrorCode::Damaged, reason)));
        }
        for (index, mut entry) in listed.into_iter().enumerate() {
            entry.index = index as u32;
            session.entries.push(Listed {
                size: entry.size,
                dir: entry.dir,
                encrypted: entry.encrypted,
            });
            out.send(|writer| wire::write_entry(writer, &entry))?;
        }
        let info = ArchiveInfo {
            version: scanned.version,
            solid: scanned.solid,
            entries: session.entries.len() as u32,
        };
        Ok(Ok((session, info)))
    }

    /// RAR 4 lists through libarchive, which decodes RAR's packed Unicode
    /// names. Non-solid RAR 4 lists cheaply: skipping an entry is a seek.
    fn list_rar4<W: Write>(
        &mut self,
        scanned: &Scan,
        out: &mut Out<W>,
    ) -> io::Result<Result<Vec<EntryInfo>, Failure>> {
        let reader = match Reader::open(&self.path) {
            Ok(reader) => reader,
            Err(failure) => return Ok(Err(failure)),
        };
        let mut listed = Vec::new();
        // libarchive reports links with size 0, so only regular files'
        // sizes are compared with the header walk.
        let mut regular = Vec::new();
        let mut failure = None;
        loop {
            let mut entry = std::ptr::null_mut();
            // SAFETY: `reader.archive` is live; libarchive fills `entry`.
            let status = unsafe { ffi::archive_read_next_header(reader.archive, &mut entry) };
            if status == ffi::ARCHIVE_EOF {
                break;
            }
            if status < ffi::ARCHIVE_WARN {
                failure = Some(reader.failure(false));
                break;
            }
            listed.push(EntryInfo {
                index: 0,
                name: ffi::entry_name(entry).unwrap_or_default(),
                display: None,
                size: entry_size(entry).unwrap_or(0),
                packed_size: None,
                crc32: None,
                blake2: None,
                dir: is_dir(entry),
                link: is_link(entry),
                // SAFETY: `entry` is the current header.
                encrypted: unsafe { ffi::archive_entry_is_data_encrypted(entry) } != 0,
                stored: false,
                unsupported: None,
            });
            regular.push(is_regular(entry));
            out.progress()?;
        }
        if listed.is_empty() {
            if let Some(failure) = failure {
                return Ok(Err(failure));
            }
        }
        // Header details, by position, when the walk saw the same entries.
        let matches = scanned.files.len() == listed.len()
            && scanned.files.iter().zip(listed.iter().zip(&regular)).all(
                |(file, (entry, &regular))| {
                    file.dir == entry.dir && (!regular || file.size == entry.size)
                },
            );
        if matches {
            for (file, entry) in scanned.files.iter().zip(&mut listed) {
                entry.crc32 = file.crc32;
                entry.packed_size = Some(file.packed);
                entry.stored = file.stored;
                entry.encrypted |= file.encrypted;
                if !file.unicode_name {
                    entry.display = legacy_display_name(&file.raw_name);
                }
            }
        }
        Ok(Ok(listed))
    }

    /// Streams `target`, and any `keep` entries passed on the way, then
    /// `Done`. A request-level failure is returned for `Failed`.
    pub fn read<W: Write>(
        &mut self,
        target: u32,
        cap: u64,
        keep: &[u32],
        out: &mut Out<W>,
    ) -> io::Result<Result<(), Failure>> {
        let target = target as usize;
        if target >= self.entries.len() {
            return Ok(Err(Failure::new(ErrorCode::BadRequest, "no such entry")));
        }
        if self
            .reader
            .as_ref()
            .is_none_or(|reader| reader.next > target)
        {
            self.reader = None;
            match Reader::open(&self.path) {
                Ok(reader) => self.reader = Some(reader),
                Err(failure) => {
                    out.send(|writer| {
                        wire::write_entry_failed(
                            writer,
                            target as u32,
                            failure.code,
                            &failure.message,
                        )
                    })?;
                    out.send(|writer| wire::write_done(writer))?;
                    return Ok(Ok(()));
                }
            }
        }
        loop {
            let reader = self.reader.as_mut().expect("reader opened above");
            let index = reader.next;
            let mut entry = std::ptr::null_mut();
            // SAFETY: `reader.archive` is live; libarchive fills `entry`.
            let status = unsafe { ffi::archive_read_next_header(reader.archive, &mut entry) };
            if status == ffi::ARCHIVE_EOF || status < ffi::ARCHIVE_WARN {
                let failure = if status == ffi::ARCHIVE_EOF {
                    Failure::new(ErrorCode::Mismatch, "entry not found")
                } else {
                    reader.failure(false)
                };
                self.reader = None;
                return self.fail_entry(target, failure, out);
            }
            reader.next += 1;
            let listed = &self.entries[index];
            let size_differs =
                is_regular(entry) && entry_size(entry).is_some_and(|size| size != listed.size);
            if size_differs || is_dir(entry) != listed.dir {
                self.reader = None;
                let failure = Failure::new(ErrorCode::Mismatch, "entry differs from the listing");
                return self.fail_entry(target, failure, out);
            }
            let (size, encrypted) = (listed.size, listed.encrypted);
            let outcome = if index == target
                || (keep.contains(&(index as u32)) && size <= cap && !encrypted)
            {
                reader.stream(index as u32, cap, encrypted, out)?
            } else if self.solid && size > 0 {
                reader.drain(size, out)?
            } else {
                // Non-solid: the next header seeks past this entry's data.
                Ok(())
            };
            if let Err(failure) = outcome {
                // The handle cannot go on after a fatal error.
                self.reader = None;
                if index != target {
                    return self.fail_entry(target, failure, out);
                }
            }
            if index == target {
                out.send(|writer| wire::write_done(writer))?;
                return Ok(Ok(()));
            }
            out.progress()?;
        }
    }

    fn fail_entry<W: Write>(
        &mut self,
        target: usize,
        failure: Failure,
        out: &mut Out<W>,
    ) -> io::Result<Result<(), Failure>> {
        out.send(|writer| {
            wire::write_entry_failed(writer, target as u32, failure.code, &failure.message)
        })?;
        out.send(|writer| wire::write_done(writer))?;
        Ok(Ok(()))
    }
}

/// Archives the worker will not list: they would only produce errors later.
fn refuse(scanned: &Scan) -> Option<Failure> {
    if scanned.headers_encrypted {
        return Some(Failure::new(ErrorCode::PasswordProtected, ""));
    }
    if scanned.volume && (scanned.later_volume || scanned.files.iter().any(|file| file.split)) {
        return Some(Failure::new(ErrorCode::MultiVolume, ""));
    }
    if scanned.version == 4 && scanned.solid {
        // libarchive reads only the first entry of a solid RAR 4 archive.
        return Some(Failure::new(ErrorCode::Unsupported, "solid RAR 4 archive"));
    }
    None
}

fn rar5_entry(file: &ScannedFile) -> EntryInfo {
    let unsupported = if file.unknown_size {
        Some(Unsupported::UnknownSize)
    } else if file.too_large_dictionary {
        Some(Unsupported::Dictionary)
    } else if file.split {
        Some(Unsupported::Split)
    } else {
        None
    };
    EntryInfo {
        index: 0,
        name: file.name.clone().unwrap_or_default(),
        display: None,
        size: file.size,
        packed_size: Some(file.packed),
        crc32: file.crc32,
        blake2: file.blake2,
        dir: file.dir,
        link: file.link,
        encrypted: file.encrypted,
        stored: file.stored,
        unsupported,
    }
}

fn entry_size(entry: *mut ffi::ArchiveEntry) -> Option<u64> {
    // SAFETY: `entry` is the archive's current header.
    unsafe {
        (ffi::archive_entry_size_is_set(entry) != 0)
            .then(|| u64::try_from(ffi::archive_entry_size(entry)).unwrap_or(0))
    }
}

fn is_dir(entry: *mut ffi::ArchiveEntry) -> bool {
    // SAFETY: `entry` is the archive's current header.
    unsafe { ffi::archive_entry_filetype(entry) & ffi::AE_IFMT == ffi::AE_IFDIR }
}

fn is_regular(entry: *mut ffi::ArchiveEntry) -> bool {
    // SAFETY: `entry` is the archive's current header.
    unsafe { ffi::archive_entry_filetype(entry) & ffi::AE_IFMT == ffi::AE_IFREG }
}

fn is_link(entry: *mut ffi::ArchiveEntry) -> bool {
    // SAFETY: `entry` is the archive's current header.
    unsafe {
        ffi::archive_entry_filetype(entry) & ffi::AE_IFMT == ffi::AE_IFLNK
            || !ffi::archive_entry_hardlink(entry).is_null()
    }
}

/// A RAR 4 name stored without its Unicode form, for display: UTF-8 when it
/// is valid UTF-8 (archivers outside Windows write that), otherwise this
/// PC's OEM code page, which is what WinRAR writes. `None` when it reads the
/// same as libarchive's byte-for-byte identity name.
fn legacy_display_name(raw: &[u8]) -> Option<String> {
    if raw.is_ascii() {
        return None;
    }
    let text = match std::str::from_utf8(raw) {
        Ok(text) => text.to_owned(),
        Err(_) => ffi::oem_text(raw)?,
    };
    Some(text.replace('\\', "/"))
}

/// A libarchive read handle and the index of the next header it returns.
struct Reader {
    archive: *mut ffi::Archive,
    /// The file behind `archive`'s callbacks, freed after `archive`.
    input: *mut Input,
    next: usize,
}

/// The archive file as libarchive's read callbacks see it. No seek callback:
/// only `archive_seek_data` seeks, and the worker never calls it.
struct Input {
    file: File,
    len: u64,
    buffer: Box<[u8]>,
    /// Reading the file failed (rather than decoding what it holds).
    failed: bool,
}

impl Reader {
    fn open(path: &OsStr) -> Result<Self, Failure> {
        let opened = File::open(path).and_then(|file| Ok((file.metadata()?.len(), file)));
        let (len, file) = match opened {
            Ok(opened) => opened,
            Err(error) => return Err(Failure::new(ErrorCode::Io, error.to_string())),
        };
        // SAFETY: plain constructor; null means out of memory.
        let archive = unsafe { ffi::archive_read_new() };
        if archive.is_null() {
            return Err(Failure::new(ErrorCode::Io, "out of memory"));
        }
        let input = Box::into_raw(Box::new(Input {
            file,
            len,
            buffer: vec![0; READ_BLOCK_BYTES].into_boxed_slice(),
            failed: false,
        }));
        let reader = Self {
            archive,
            input,
            next: 0,
        };
        // SAFETY: `archive` is live and not yet open; `input` stays valid
        // until `Drop` frees it after the handle.
        let status = unsafe {
            ffi::archive_read_support_format_rar(archive);
            ffi::archive_read_support_format_rar5(archive);
            ffi::archive_read_set_read_callback(archive, read_input);
            ffi::archive_read_set_skip_callback(archive, skip_input);
            ffi::archive_read_set_callback_data(archive, input.cast());
            ffi::archive_read_open1(archive)
        };
        if status != ffi::ARCHIVE_OK {
            return Err(Failure::new(
                ErrorCode::Io,
                "the archive could not be opened",
            ));
        }
        Ok(reader)
    }

    /// The last error, as a failure of an entry that is or is not encrypted.
    fn failure(&self, encrypted: bool) -> Failure {
        // SAFETY: `input` lives as long as `self`; no callback is running.
        let unreadable = unsafe { (*self.input).failed };
        let code = if unreadable {
            ErrorCode::Io
        } else if encrypted {
            ErrorCode::Encrypted
        } else {
            ErrorCode::Damaged
        };
        Failure::new(code, ffi::error_text(self.archive))
    }

    /// Sends the current entry's data as chunks, then `EntryEnd`, or
    /// `EntryFailed`. `Err` means the handle hit a fatal error.
    fn stream<W: Write>(
        &mut self,
        index: u32,
        cap: u64,
        encrypted: bool,
        out: &mut Out<W>,
    ) -> io::Result<Result<(), Failure>> {
        let mut total = 0_u64;
        let mut pending = Vec::with_capacity(wire::CHUNK_BYTES);
        loop {
            let mut block: *const c_void = std::ptr::null();
            let mut size = 0_usize;
            let mut offset = 0_i64;
            // SAFETY: `self.archive` is live; libarchive fills the outputs.
            let status = unsafe {
                ffi::archive_read_data_block(self.archive, &mut block, &mut size, &mut offset)
            };
            if status == ffi::ARCHIVE_EOF {
                break;
            }
            if status < ffi::ARCHIVE_WARN {
                let failure = self.failure(encrypted);
                out.send(|writer| {
                    wire::write_entry_failed(writer, index, failure.code, &failure.message)
                })?;
                return Ok(if status == ffi::ARCHIVE_FATAL {
                    Err(failure)
                } else {
                    Ok(())
                });
            }
            out.progress()?;
            if size == 0 {
                continue;
            }
            // RAR data is contiguous: libarchive's offsets never skip.
            let end = total.saturating_add(size as u64);
            if u64::try_from(offset).ok() != Some(total) || end > cap {
                let (code, message) = if end > cap {
                    (ErrorCode::TooLarge, "entry exceeds the read limit")
                } else {
                    (ErrorCode::Damaged, "entry data out of order")
                };
                out.send(|writer| wire::write_entry_failed(writer, index, code, message))?;
                return Ok(Ok(()));
            }
            // SAFETY: libarchive returned `size` readable bytes at `block`,
            // valid until the next read call on this handle.
            let mut bytes = unsafe { std::slice::from_raw_parts(block.cast::<u8>(), size) };
            while !bytes.is_empty() {
                let take = (wire::CHUNK_BYTES - pending.len()).min(bytes.len());
                pending.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                if pending.len() == wire::CHUNK_BYTES {
                    out.send(|writer| wire::write_chunk(writer, index, &pending))?;
                    pending.clear();
                }
            }
            total = end;
        }
        if !pending.is_empty() {
            out.send(|writer| wire::write_chunk(writer, index, &pending))?;
        }
        out.send(|writer| wire::write_entry_end(writer, index, total))?;
        out.flush()?;
        Ok(Ok(()))
    }

    /// Decodes and discards the current entry, which a solid archive needs
    /// before the next one.
    fn drain<W: Write>(&mut self, size: u64, out: &mut Out<W>) -> io::Result<Result<(), Failure>> {
        if size <= SKIP_IN_ONE_CALL_BYTES {
            // SAFETY: `self.archive` is live.
            let status = unsafe { ffi::archive_read_data_skip(self.archive) };
            return Ok(if status == ffi::ARCHIVE_FATAL {
                Err(self.failure(false))
            } else {
                Ok(())
            });
        }
        loop {
            let mut block: *const c_void = std::ptr::null();
            let mut length = 0_usize;
            let mut offset = 0_i64;
            // SAFETY: `self.archive` is live; libarchive fills the outputs.
            let status = unsafe {
                ffi::archive_read_data_block(self.archive, &mut block, &mut length, &mut offset)
            };
            if status == ffi::ARCHIVE_EOF {
                return Ok(Ok(()));
            }
            if status == ffi::ARCHIVE_FATAL {
                return Ok(Err(self.failure(false)));
            }
            if status < ffi::ARCHIVE_WARN {
                return Ok(Ok(()));
            }
            out.progress()?;
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: `self.archive` came from archive_read_new and is freed once;
        // `self.input` came from Box::into_raw and is freed once, after the
        // handle that calls back into it.
        unsafe {
            ffi::archive_read_free(self.archive);
            drop(Box::from_raw(self.input));
        }
    }
}

/// libarchive's read callback: the next block of the file.
unsafe extern "C" fn read_input(
    archive: *mut ffi::Archive,
    data: *mut c_void,
    block: *mut *const c_void,
) -> isize {
    // SAFETY: `data` is the reader's `Input`; libarchive calls back only on
    // this thread, inside a call made through that reader's handle.
    let input = unsafe { &mut *data.cast::<Input>() };
    match input.file.read(&mut input.buffer) {
        Ok(length) => {
            // SAFETY: libarchive passes a valid place for the block pointer.
            unsafe { *block = input.buffer.as_ptr().cast() };
            length as isize
        }
        Err(error) => {
            input_failed(archive, input, &error);
            -1
        }
    }
}

/// libarchive's skip callback: a seek forward, but never past the end (0
/// then has libarchive read up to the end and report the truncation).
unsafe extern "C" fn skip_input(
    archive: *mut ffi::Archive,
    data: *mut c_void,
    request: i64,
) -> i64 {
    // SAFETY: as in `read_input`.
    let input = unsafe { &mut *data.cast::<Input>() };
    let skipped = input.file.stream_position().and_then(|position| {
        let fits = u64::try_from(request)
            .is_ok_and(|forward| forward <= input.len.saturating_sub(position));
        if !fits {
            return Ok(0);
        }
        input.file.seek(SeekFrom::Current(request))?;
        Ok(request)
    });
    skipped.unwrap_or_else(|error| {
        input_failed(archive, input, &error);
        -1
    })
}

/// Marks the input unreadable and gives libarchive the error text, which
/// names no path: libarchive never learns it.
fn input_failed(archive: *mut ffi::Archive, input: &mut Input, error: &io::Error) {
    const EIO: c_int = 5;
    input.failed = true;
    let text = CString::new(error.to_string().replace('\0', "")).unwrap_or_default();
    // SAFETY: `archive` is live; "%s" consumes the one C string passed.
    unsafe { ffi::archive_set_error(archive, EIO, c"%s".as_ptr(), text.as_ptr()) };
}

#[cfg(test)]
mod tests;
